"""Run the mount cases only inside a disposable XFS workspace host."""

import hashlib
import os
import subprocess
from itertools import permutations
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import pytest
from workspace_collaboration import test_service as shared

from app.domains.workspace_collaboration import joint, permit, service
from app.domains.workspace_collaboration.models import CollaborationState
from app.workspace_host.joint import compose, live, rebase, sandbox, tools, trees
from app.workspace_host.joint.coordinator import Coordinator
from app.workspace_host.layout import Layout


def test_independent_tokens_and_exclusive_changes():
    layer = compose.File("a.py", (b"    return x*1+0  # unchanged\n", False))
    layer.apply("a", (b"    return x*2+0  # unchanged\n", False), ["1"])
    layer.apply("b", (b"    return x*1+3  # unchanged\n", False), ["1"])
    assert layer.value[0] == b"    return x*2+3  # unchanged\n"
    with pytest.raises(compose.Conflict):
        layer.apply("c", (b"    return x*4+0  # unchanged\n", False), ["1"])


def line(expr):
    return f"    return {expr}\n".encode(), False


def test_nested_wrapper_keeps_the_unique_operand_and_its_owner():
    base = line("a - b")
    peer = line("min(max(a - b, floor), a)")
    own = line("a - min(b, 500)")
    merged = line("min(max(a - min(b, 500), floor), a)")
    assert rebase.combine("price.py", base, peer, own) == merged
    assert rebase.combine("price.py", base, own, peer) == merged
    with pytest.raises(compose.Conflict):
        rebase.combine("price.py", base, line("min(max(a - b, floor), a - c)"), own)


def test_preserve_operand_spelling_across_wrapper_projection():
    base = line("amount - coupon")
    peer = line("max(amount - min(coupon, 500), min(floor, amount))")
    own = line("((amount * 90 // 100) if is_member else amount) - coupon")
    expected = line("max(((amount * 90 // 100) if is_member else amount) - min(coupon, 500), min(floor, amount))")
    assert rebase.combine("price.py", base, peer, own) == expected
    layer = compose.File("price.py", base)
    layer.apply("peer", peer, ["1"])
    assert layer.extract("own", base, None, expected)[0] == own


@pytest.mark.parametrize("order", list(permutations("abc")))
def test_wrapper_and_two_operand_edits_are_reversible_in_every_order(order):
    original = line("amount - coupon")
    edits = {
        "a": line("(amount * 9 // 10 if is_member else amount) - coupon"),
        "b": line("amount - min(coupon, 500)"),
        "c": line("max(minimum, amount - coupon)"),
    }
    layer = compose.File("price.py", original)
    for owner in order:
        previous = layer.value
        layer.apply(owner, edits[owner], ["1"])
        if previous != original:
            assert rebase.combine("price.py", original, previous, edits[owner]) == layer.value
    assert layer.value == line("max(minimum, (amount * 9 // 10 if is_member else amount) - min(coupon, 500))")


@pytest.mark.parametrize(
    ("peer", "proposed"),
    [
        ("max(0, a - b)", "abs(a - b)"),
        ("a + b", "a * b"),
        ("max(a - b, a - b)", "a - min(b, 5)"),
        ("a - charge(b)", "a * 2 - b"),
        ("a - b[0]", "a * 2 - b"),
        ("a - min(b, 5)", "a - min(b, 3)"),
        ("a - min(b, 5)", "a*2-b"),
    ],
)
def test_no_ambiguous_or_lossy_expression_rebase(peer, proposed):
    with pytest.raises(compose.Conflict):
        rebase.combine("price.py", line("a - b"), line(peer), line(proposed))


xfs = pytest.mark.skipif(os.environ.get("RUN_JOINT_XFS") != "1", reason="requires an isolated XFS systemd node")


def git(root, *args):
    return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()


SOURCE = "def price(x):\n    return x * 1 + 0\n"
TEST = "import unittest\nfrom price import price\nclass Check(unittest.TestCase):\n    def test_floor(self):\n        self.assertGreaterEqual(price(10), 0)\n"


def begin(node, task, source, job="first"):
    repo = node.layout.task(task) / "shop"
    repo.parent.mkdir(exist_ok=True)
    if not repo.exists():
        git(repo.parent, "clone", "-q", str(source), "shop")
    sha = git(repo, "rev-parse", "HEAD")
    metadata = {
        "repository_id": "shop",
        "repo_url": str(source),
        "branch_name": "main",
        "rel_path": "shop",
        "base_commit_sha": sha,
    }
    inventory = trees.digest(
        {"shop/" + file.name: [hashlib.sha256(file.read_bytes()).hexdigest(), False] for file in repo.glob("*.py")}
    )
    path = node.prepare(task, job, 1, "space", [metadata], "input", 1, inventory)
    node.bind(task, job, 1, task + job)
    return Path(path) / "shop"


@pytest.fixture
def store(tmp_path):
    node = Coordinator(Layout(str(tmp_path / "host")))
    repo = tmp_path / "src"
    repo.mkdir()
    git(repo, "init", "-b", "main")
    git(repo, "config", "user.name", "Test")
    git(repo, "config", "user.email", "test@example.invalid")
    (repo / "price.py").write_text(SOURCE)
    (repo / "test_price.py").write_text(TEST)
    git(repo, "add", ".")
    git(repo, "commit", "-m", "base")
    return node, repo


def start(node, task, tool, **args):
    data = {"sid": node.state(task)["session"], "call": uuid4().hex, "tool": tool, "input": args}
    tools.invoke(node, "begin", data)
    return data


def read(node, task, name="price.py"):
    data = start(node, task, "read", path="shop/" + name)
    value = (node.views / task / "shop" / name).read_text()
    tools.invoke(node, "end", data)
    return value


def edit(node, task, old, new, name="price.py"):
    code = read(node, task, name)
    assert old in code
    data = start(node, task, "edit", path="shop/" + name)
    (node.views / task / "shop" / name).write_text(code.replace(old, new))
    tools.invoke(node, "end", data)


def evidence(node, task):
    result = node.evidence(task, wait=55)
    assert result["status"] != "pending"
    return result


@xfs
def test_stale_edit_is_retargeted_but_full_write_is_never_replayed(store):
    node, repo = store
    for task in "abc":
        begin(node, task, repo)
        assert read(node, task) == SOURCE
    edit(node, "a", "* 1", "* 2")
    with pytest.raises(live.Stale):
        start(node, "c", "write", path="shop/price.py", content=SOURCE)
    args = {"path": "shop/price.py", "oldString": "    return x * 1 + 0", "newString": "    return x * 1 + 3"}
    data = {"sid": "bfirst", "call": uuid4().hex, "tool": "edit", "input": args}
    change = tools.invoke(node, "begin", data)["replacement"]
    assert change == {"oldString": "    return x * 2 + 0", "newString": "    return x * 2 + 3"}
    path = node.views / "b/shop/price.py"
    path.write_text(path.read_text().replace(change["oldString"], change["newString"]))
    result = tools.invoke(node, "end", data)
    assert "Combined: return x * 2 + 3" in result["feedback"]
    assert "This task alone: return x * 1 + 3" in result["feedback"]
    assert read(node, "a") == read(node, "c") == path.read_text()
    data["call"] = uuid4().hex
    args.update(oldString="    return x * 1 + 3", newString="    return x * 1 + 5")
    change = tools.invoke(node, "begin", data)["replacement"]
    assert change == {"oldString": "    return x * 2 + 3", "newString": "    return x * 2 + 5"}
    path.write_text(path.read_text().replace(change["oldString"], change["newString"]))
    tools.invoke(node, "end", data)
    node.withdraw("a")
    assert read(node, "b") == SOURCE.replace("+ 0", "+ 5")


@xfs
def test_concurrent_edit_can_continue_immediately_on_the_rebased_result(store):
    node, repo = store
    calls = {}
    for task in "ab":
        begin(node, task, repo)
        read(node, task)
        calls[task] = start(node, task, "edit", path="shop/price.py")
    (node.views / "a/shop/price.py").write_text(SOURCE.replace("* 1", "* 2"))
    path = node.views / "b/shop/price.py"
    path.write_text(SOURCE.replace("+ 0", "+ 3"))
    for data in calls.values():
        tools.invoke(node, "end", data)
    assert path.read_text() == SOURCE.replace("* 1 + 0", "* 2 + 3")
    data = start(node, "b", "edit", path="shop/price.py", oldString="* 2 + 3", newString="* 2 + 4")
    path.write_text(path.read_text().replace("+ 3", "+ 4"))
    tools.invoke(node, "end", data)
    assert read(node, "a") == SOURCE.replace("* 1 + 0", "* 2 + 4")
    node.checkpoint("b", "first", 1, stop=True)
    assert (node.layout.task("b") / "shop/price.py").read_text() == SOURCE.replace("+ 0", "+ 4")


@xfs
def test_repeated_overwrite_is_held_without_changing_either_delivery(store):
    node, repo = store
    for task in "ab":
        begin(node, task, repo)
    edit(node, "a", "* 1", "* 2")
    heads = [node.state(t)["head"] for t in "ab"]
    with pytest.raises(compose.Conflict):
        edit(node, "b", "* 2", "* 3")
    with pytest.raises(ValueError, match="Stop writing"):
        edit(node, "b", "* 2", "* 3")
    with pytest.raises(ValueError, match="held for review"):
        start(node, "b", "shell", command="echo replace > shop/price.py")
    assert [node.state(t)["head"] for t in "ab"] == heads
    assert read(node, "b") == SOURCE.replace("* 1", "* 2")
    node.checkpoint("b", "first", 1, stop=True)
    assert not git(node.layout.task("b") / "shop", "diff")


@xfs
def test_joint_retraction_partial_landing_and_new_base(store):
    node, repo = store
    for task in "abc":
        begin(node, task, repo)
    edit(node, "a", "* 1", "* 0.5")
    assert "* 0.5" in read(node, "b")
    edit(node, "b", "+ 0", "+ 7")
    assert "* 0.5 + 7" in read(node, "c")
    with pytest.raises(compose.Conflict):
        edit(node, "c", "* 0.5", "* 2")
    assert evidence(node, "c")["status"] == "unfinished"
    node.checkpoint("c", "first", 1, stop=True, cancel=True)
    edit(node, "b", "+ 7", "+ -7")
    # The change intentionally breaks a project assertion, not the composition.
    result = evidence(node, "a")
    assert result["status"] == "verified"
    assert [r["label"] for r in result["runs"]] == ["replay", "composition"]
    assert "* 0.5 + -7" in read(node, "a")
    edit(node, "b", "+ -7", "+ -2")
    assert evidence(node, "a")["status"] == "verified"
    for task in "ab":
        node.checkpoint(task, "first", 1, stop=True)
        checkout = node.layout.task(task) / "shop"
        expected = SOURCE.replace("* 1", "* 0.5") if task == "a" else SOURCE.replace("+ 0", "+ -2")
        assert (checkout / "price.py").read_text() == expected
        assert git(checkout, "diff", "--name-only") == "price.py"
        assert not git(checkout, "diff", "--cached")
    # Simulate the manually approved remote A commit, then apply the adjusted B patch on its new anchor.
    (repo / "price.py").write_bytes((node.layout.task("a") / "shop/price.py").read_bytes())
    git(repo, "commit", "-am", "accepted A")
    node.withdraw("a")
    owner = node.layout.task("b") / "shop"
    git(owner, "fetch", "origin")
    git(owner, "checkout", "-f", "origin/main")
    (owner / "price.py").write_text((repo / "price.py").read_text().replace("+ 0", "+ -2"))
    begin(node, "b", repo, "next")
    fresh = evidence(node, "b")
    assert list(fresh["members"]) == ["b"]
    assert fresh["status"] == "verified"
    assert git(owner, "diff").endswith("+    return x * 0.5 + -2")
    with pytest.raises(ValueError, match="fenced"):
        node.checkpoint("b", "first", 1)


@xfs
def test_test_file_is_an_owned_edit_and_late_install_is_still_fenced(store):
    node, repo = store
    begin(node, "q", repo)
    edit(node, "q", "price(10)", "0", "test_price.py")
    edit(node, "q", "* 1", "* 2")
    assert evidence(node, "q")["status"] == "verified"
    live = node.layout.task("q") / "shop"
    (live / "test_price.py").write_text("# human\n")
    with pytest.raises(ValueError, match="changed outside"):
        node.checkpoint("q", "first", 1)
    assert (live / "price.py").read_text() == SOURCE


@xfs
def test_overlay_reports_new_changed_deleted_and_rejects_links(store):
    node, repo = store
    tree = begin(node, "p", repo)
    cmd = 'python3 -c \'open("new","w").write("yes")\'; echo extra >>price.py; rm test_price.py'
    code, _, delta = sandbox.run(tree, cmd)
    assert code == 0 and delta["new"][0] == b"yes"
    assert delta["price.py"][0].endswith(b"extra\n") and delta["test_price.py"] is None
    assert (tree / "price.py").read_text() == SOURCE
    assert not (tree / "new").exists()
    with pytest.raises(ValueError):
        sandbox.run(tree, "ln -s /etc/passwd outside")
    code, _, delta = sandbox.run(tree, "python -m py_compile price.py")
    assert code == 0 and not delta
    code, _, delta = sandbox.run(tree, "mkdir pkg; echo hello > pkg/new")
    assert code == 0 and delta == {"pkg/new": (b"hello\n", False)}
    (tree / "pkg").mkdir()
    (tree / "pkg/original").write_text("keep")
    with pytest.raises(ValueError):
        sandbox.run(tree, "rm -r pkg; mkdir pkg; echo replaced > pkg/new")
    assert (tree / "pkg/original").read_text() == "keep"


environment = shared.environment


def test_review_acceptance_is_scoped_to_revision_driver_and_lease(environment, monkeypatch):
    db, task, _ = environment
    state = shared.enabled(environment)
    snapshot = state["snapshot_id"]
    task.task_meta_json = {
        **task.task_meta_json,
        "joint": {
            "job": "job",
            "epoch": 1,
            "running": False,
            "snapshot": snapshot,
            "revision": "revision",
            "matches": True,
            "cancelled": False,
        },
    }
    facts = {
        "key": "a" * 64,
        "revision": "revision",
        "status": "review",
        "members": {"a": "revision"},
        "runs": [],
        "paths": [],
    }
    monkeypatch.setattr(joint, "call", lambda *a, **k: facts)
    request = SimpleNamespace(snapshot_id=snapshot, binding_id=state["binding_id"])
    decision = SimpleNamespace(snapshot_id=snapshot, version=facts["key"], **shared.fence(state))
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    assert joint.accept(db, task, "u", decision)["joint"]["accepted"]
    assert permit.issue(db, task, "u", request)["version"] == facts["key"]
    with pytest.raises(service.CollaborationError, match="driver"):
        permit.issue(db, task, "guest", request)
    facts["key"] = "b" * 64
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    facts["key"] = decision.version
    db.get(CollaborationState, task.id).lease_epoch += 1
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)


@xfs
def test_edit_shell_bidirectional_stale_script_and_withdrawal(store):
    node, repo = store
    for task in "abc":
        begin(node, task, repo)
    assert read(node, "b") == SOURCE
    edit(node, "a", "return", "x += 1\n    return")
    with pytest.raises(live.Stale):
        start(node, "b", "edit", path="shop/price.py")
    cmd = "cat shop/price.py; sed -i '/return/i\\    x += 2' shop/price.py"
    shell = start(node, "b", "shell", command=cmd)
    result = tools.invoke(node, "exec", dict(shell, cmd=cmd))
    assert "x += 1" in result["stdout"]
    tools.invoke(node, "end", shell)
    assert "x += 1\n    x += 2" in read(node, "a")
    cmd = "touch shop/new; echo '# write' >> shop/price.py"
    shell = start(node, "c", "shell", command=cmd)
    tools.invoke(node, "exec", dict(shell, cmd=cmd))
    edit(node, "a", "x += 1", "x += 3")
    with pytest.raises(live.Stale):
        tools.invoke(node, "end", shell)
    assert not (node.views / "c/shop/new").exists()
    assert "x += 3" in read(node, "b")
    node.withdraw("a")
    assert read(node, "b") == SOURCE.replace("return", "x += 2\n    return")
    node.checkpoint("b", "first", 1, stop=True)
    assert (node.layout.task("b") / "shop/price.py").read_text() == SOURCE.replace("return", "x += 2\n    return")


@xfs
def test_shell_repins_before_execution_but_does_not_replay(store):
    node, repo = store
    for task in "ab":
        begin(node, task, repo)
    edit(node, "a", "* 1", "* 2")
    cmd = "cat shop/price.py; echo 'one' >> shop/runs"
    shell = start(node, "b", "shell", command=cmd)
    node.withdraw("a")
    result = tools.invoke(node, "exec", dict(shell, cmd=cmd))
    assert result["stdout"] == SOURCE
    with pytest.raises(ValueError, match="does not match"):
        tools.invoke(node, "exec", dict(shell, cmd=cmd))
    tools.invoke(node, "end", shell)
    node.checkpoint("b", "first", 1, stop=True)
    shop = node.layout.task("b") / "shop"
    assert (shop / "price.py").read_text() == SOURCE
    assert (shop / "runs").read_text() == "one\n"


@xfs
def test_foreign_symbol_and_draft_isolation(store):
    node, repo = store
    for task in "ab":
        begin(node, task, repo)
    edit(node, "a", "return", "fee = 10\n    return")
    with pytest.raises(compose.Conflict, match="peer definition"):
        edit(node, "b", "+ 0", "+ fee")
    assert read(node, "b").endswith("+ 0\n")
    cut = node.checkpoint("b", "first", 1, stop=True)
    assert cut["status"] in {"pending", "unfinished"}
    assert evidence(node, "b")["status"] == "unfinished"
    assert not git(node.layout.task("b") / "shop", "diff")


@xfs
def test_script_cannot_export_a_copy_of_another_task(store):
    node, repo = store
    for task in "ab":
        begin(node, task, repo)
    edit(node, "a", "* 1", "* 2")
    cmd = "cp shop/price.py shop/other.py; echo 'attempt' > shop/extra"
    shell = start(node, "b", "shell", command=cmd)
    tools.invoke(node, "exec", dict(shell, cmd=cmd))
    with pytest.raises(compose.Conflict, match="Copied joint"):
        tools.invoke(node, "end", shell)
    node.checkpoint("b", "first", 1, stop=True)
    assert not git(node.layout.task("b") / "shop", "status", "--porcelain")


@xfs
def test_private_input_never_reaches_peer_and_empty_task_cannot_ship(store):
    node, repo = store
    begin(node, "a", repo)
    node.checkpoint("a", "first", 1, stop=True)
    path = node.layout.task("a") / "shop/price.py"
    path.write_text(SOURCE + "# local only\n")
    begin(node, "a", repo, "second")
    begin(node, "b", repo)
    assert "local only" in read(node, "a")
    assert read(node, "b") == SOURCE
    node.checkpoint("b", "first", 1, stop=True)
    node.withdraw("a")
    assert evidence(node, "b")["status"] == "unfinished"


@xfs
def test_empty_peer_cannot_be_replaced_by_a_model_draft(store, monkeypatch):
    node, repo = store
    for task in "ab":
        begin(node, task, repo)
    edit(node, "a", "return", "peer = 42\n    return")
    assert "peer" in read(node, "b")
    monkeypatch.setattr("httpx.Client.request", lambda *_a, **_kw: pytest.fail("unexpected model call"))
    node.checkpoint("b", "first", 1, stop=True)
    assert evidence(node, "b")["status"] == "unfinished"
    assert not git(node.layout.task("b") / "shop", "diff")


def test_clean_delivery_requires_no_business_verdict_and_approval_expires_on_new_tip(environment, monkeypatch):
    db, task, _ = environment
    state = shared.enabled(environment)
    snapshot = state["snapshot_id"]
    joint.save(
        task,
        {
            "job": "job",
            "epoch": 1,
            "running": False,
            "snapshot": snapshot,
            "revision": "revision",
            "matches": True,
            "cancelled": False,
        },
    )
    facts = {
        "key": "a" * 64,
        "revision": "revision",
        "status": "verified",
        "members": {task.id: "revision"},
        "runs": [{"label": "replay", "status": "passed", "count": 1}],
        "paths": ["repo/x.ts"],
    }
    repo = {
        "repository": "r",
        "base": "base",
        "target": "base",
        "tree": "tree",
        "patch": "patch",
        "limited": False,
        "order": [task.id],
    }
    plan = {"status": "ready", "version": "1" * 64, "repositories": [repo]}

    def call(task, action, **kwargs):
        assert action in {"evidence", "delivery"}
        return facts if action == "evidence" else plan

    monkeypatch.setattr(joint, "call", call)
    request = SimpleNamespace(snapshot_id=snapshot, binding_id=state["binding_id"])
    stage = permit.issue(db, task, "u", request)
    assert stage["purpose"] == "stage"
    assert stage["projections"] == [["r", "base", "tree", "patch"]]
    prepared = SimpleNamespace(**vars(request), version=stage["version"])
    applied = permit.finalize(db, task, "u", prepared)
    assert applied["purpose"] == "apply" and applied["signature"] != stage["signature"]
    repo.update(target="next", tree="rebased")
    plan.update(version="2" * 64)
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    review = joint.assessment(db, task, db.get(CollaborationState, task.id))
    decision = SimpleNamespace(snapshot_id=snapshot, version=review["version"], **shared.fence(state))
    assert joint.accept(db, task, "u", decision)["joint"]["accepted"]
    with pytest.raises(service.CollaborationError, match="Prepared delivery"):
        permit.finalize(db, task, "u", prepared)
    assert permit.issue(db, task, "u", request)["projections"] == [["r", "next", "rebased", "patch"]]
    repo.update(target="later")
    plan.update(version="3" * 64)
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)
    facts.update(status="independent_failed")
    with pytest.raises(service.CollaborationError, match="review"):
        permit.issue(db, task, "u", request)

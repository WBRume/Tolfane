from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import documents
from app.workspace_host.joint import compose, document_review, markdown

NAME = "售后.md"
TITLE = "# 售后\n"
A = "\n## 期限\n退货限7天。\n"
B = "\n## 服务承诺\n支持14天退货。\n"
C = "\n## 运费\n由平台承担。\n"


def md(body):
    return (TITLE + body).encode(), False


def test_three_tasks_create_one_file_and_only_keep_their_sections():
    layer = compose.file_layer(NAME, None)
    edits = {}
    for actor, body, expected in [("a", A, A), ("b", A + B, B), ("c", A + C + B, C)]:
        edits[actor] = layer.extract(actor, None, None, md(body))
        assert edits[actor][0] == md(expected)
        layer.apply(actor, *edits[actor])
        assert layer.value == md(body)
    compose._check_orders(layer, edits)
    fixed = B.replace("14", "7")
    update = layer.extract("b", *edits["b"], md(A + C + fixed))
    assert update[0] == md(fixed)
    remaining = compose.file_layer(NAME, None)
    remaining.apply("b", *update)
    remaining.apply("a", *edits["a"])
    assert remaining.value == md(A + fixed)


@pytest.mark.parametrize("attempt", [B, A.replace("7", "3") + B, A + A, A + "\n## 期限\n改写\n", A + "\n~~~\n## 运费"])
def test_cannot_lose_replace_duplicate_or_hide_a_peer(attempt):
    layer = compose.file_layer(NAME, None)
    layer.apply("a", *layer.extract("a", None, None, md(A)))
    with pytest.raises(compose.Conflict):
        layer.extract("b", None, None, md(attempt))


def test_titles_and_examples_and_tables():
    first = "\n## 费用\n|商品|价格|\n|---|---|\n|衣服|29|\n~~~md\n## 示例\n~~~\n"
    assert list(markdown.parse(md(first + B))[1]) == ["费用", "服务承诺"]
    layer = compose.file_layer(NAME, None)
    layer.apply("a", *layer.extract("a", None, None, md(first)))
    with pytest.raises(compose.Conflict):
        layer.extract("b", None, None, (md(first + B)[0].replace(b"# ", b"# X", 1), False))
    assert layer.value == md(first)


def test_copied_body_and_nested_sections():
    layer = compose.file_layer(NAME, None)
    layer.apply("a", *layer.extract("a", None, None, md(A)))
    with pytest.raises(compose.Conflict, match="复制"):
        layer.extract("b", None, None, md(A + A.replace("期限", "细则")))
    parts = document_review.sections("# 售后\n## 期限\n### 线上\n7天\n### 线下\n14天\n")
    assert [part["title"] for part in parts] == ["期限 / 线上", "期限 / 线下"]


def test_existing_file_and_binary_still_use_the_original_path():
    layer = compose.file_layer(NAME, md(A + B))
    layer.apply("a", *layer.extract("a", md(A + B), None, md(A.replace("7", "14") + B)))
    assert layer.extract("b", md(A + B), None, md(A.replace("7", "14") + B + C))[0] == md(A + B + C)
    binary = compose.file_layer("a.docx", None)
    binary.apply("a", (b"PK\0x", False), None)
    with pytest.raises(compose.Conflict):
        binary.extract("b", None, None, (b"PK\0b", False))


def test_quote_validation_and_unknown_on_failure():
    parts = document_review.sections(TITLE + A + B)
    item = {"left": 0, "right": 1, "a": "限7天", "b": "14天", "reason": "第8天能否退货"}
    response = {"status": "conflict", "issues": [item]}
    result = document_review.verify_quotes(parts, response)
    assert [p["line"] for p in result["issues"][0]["passages"]] == [3, 6]
    for invalid in [{"right": 0}, {"right": -1}, {"a": "不在原文"}, {"left": True}]:
        with pytest.raises(ValueError):
            document_review.verify_quotes(parts, {**response, "issues": [{**item, **invalid}]})
    with pytest.raises(ValueError):
        document_review.verify_quotes(parts, {"status": "unknown", "issues": []})


def test_only_explicit_chat_and_same_workspace_path_can_enrol(monkeypatch):
    task = SimpleNamespace(id="a")
    job = SimpleNamespace(creator_id="u")
    source = SimpleNamespace(task_id="a", creator_id="u", content="请写《售后.md》")
    db = SimpleNamespace(get=lambda *args: source)
    monkeypatch.setattr(documents.service, "has_repository_bindings", lambda *args: False)
    assert not documents.requested(db, task, job, "s", None)
    source.content = "共写《售后.md》，完善退款"
    assert documents.requested(db, task, job, "s", None) == NAME
    source.task_id = "b"
    assert not documents.requested(db, task, job, "s", None)
    source.task_id = "a"
    source.content = "共写《../售后.md》"
    with pytest.raises(ValueError):
        documents.requested(db, task, job, "s", None)
